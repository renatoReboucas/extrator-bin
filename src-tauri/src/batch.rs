use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::{audio_bank, bin_format, fallback, ffmpeg};

/// Limite de tamanho para extrair/descompactar um `.bin` (5 GB).
pub const MAX_UNPACK_BYTES: u64 = 5 * 1024 * 1024 * 1024;
/// Limite de tamanho total para compactar arquivos em um `.bin` (10 GB).
pub const MAX_PACK_BYTES: u64 = 10 * 1024 * 1024 * 1024;
const BYTES_POR_GB: u64 = 1024 * 1024 * 1024;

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
    /// Nomes de `.bin` específicos da pasta de origem (só no modo extração).
    /// Lista ausente ou vazia processa todos os `.bin` da pasta em lote.
    #[serde(default)]
    pub selected_files: Vec<String>,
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
        files = selecionar_arquivos(&files, &request.selected_files)?;
        validar_limite_dos_bins(&files)?;
    } else {
        let total_bytes = somar_tamanhos(&files)?;
        validar_limite_compactacao(total_bytes)?;
    }
    let avisos_ids = if request.mode == Mode::Pack {
        avisos_ids_numericos(&files)
    } else {
        Vec::new()
    };
    let jobs = plan_jobs(files, request.mode, &source);
    let total: usize = jobs.iter().map(Job::outputs).sum();

    let mut result = BatchResult {
        total,
        successes: 0,
        failed: 0,
        errors: Vec::new(),
        notes: avisos_ids,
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

/// Lista os nomes dos `.bin` do nível superior de `source_dir`, ordenados por ID numérico.
/// Usada pela UI para o seletor de `.bin` específicos.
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

/// Extrai o primeiro ID numérico contínuo do nome do arquivo (sem a extensão).
/// Ex.: `1.wav` → 1, `0001.wav` → 1, `VOICEALL_002.wav` → 2.
fn extract_numeric_id(name: &str) -> Option<u64> {
    let stem = Path::new(name)
        .file_stem()
        .and_then(|valor| valor.to_str())
        .unwrap_or(name);
    let bytes = stem.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let inicio = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            return stem[inicio..i].parse::<u64>().ok();
        }
        i += 1;
    }
    None
}

/// Ordena por ID numérico crescente. Nomes sem número ficam ao final, em ordem
/// alfabética; empates de ID usam o nome completo em minúsculas.
fn sort_by_numeric_id(files: &mut [PathBuf]) {
    files.sort_by_cached_key(|path| {
        let nome = path
            .file_name()
            .map(|nome| nome.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let id = extract_numeric_id(&nome);
        (id.is_none(), id.unwrap_or(0), nome)
    });
}

/// Valida os nomes escolhidos na UI e devolve apenas os caminhos selecionados,
/// preservando a ordem da pasta. Lista vazia devolve todos os arquivos.
fn selecionar_arquivos(files: &[PathBuf], selecionados: &[String]) -> Result<Vec<PathBuf>> {
    if selecionados.is_empty() {
        return Ok(files.to_vec());
    }
    let mut vistos = HashSet::new();
    let mut alvos = Vec::new();
    for selecionado in selecionados {
        let nome = selecionado.trim();
        let nome_simples = !nome.is_empty()
            && Path::new(nome).file_name().and_then(|valor| valor.to_str()) == Some(nome)
            && !nome.contains(['/', '\\']);
        if !nome_simples || !nome.to_lowercase().ends_with(".bin") {
            bail!("arquivo .bin selecionado inválido: {selecionado}");
        }
        let chave = nome.to_lowercase();
        if !vistos.insert(chave.clone()) {
            continue;
        }
        let caminho = files
            .iter()
            .find(|path| {
                path.file_name()
                    .map(|valor| valor.to_string_lossy().to_lowercase() == chave)
                    .unwrap_or(false)
            })
            .cloned()
            .ok_or_else(|| {
                anyhow!(
                    "arquivo .bin selecionado não encontrado na pasta de origem: {selecionado}"
                )
            })?;
        alvos.push(caminho);
    }
    Ok(files
        .iter()
        .filter(|path| alvos.contains(path))
        .cloned()
        .collect())
}

/// Confere se um tamanho está dentro do limite informado.
fn validar_limite(tamanho: u64, maximo: u64, acao: &str) -> Result<()> {
    if tamanho > maximo {
        let gb = |bytes: u64| bytes as f64 / BYTES_POR_GB as f64;
        bail!(
            "tamanho de {:.2} GB excede o limite de {:.0} GB para {acao}",
            gb(tamanho),
            gb(maximo)
        );
    }
    Ok(())
}

/// Valida o limite de 5 GB para extrair/descompactar um `.bin`.
pub fn validar_limite_extracao(tamanho: u64) -> Result<()> {
    validar_limite(tamanho, MAX_UNPACK_BYTES, "extrair/descompactar")
}

/// Valida o limite de 10 GB para compactar/Converter arquivos em `.bin`.
pub fn validar_limite_compactacao(tamanho: u64) -> Result<()> {
    validar_limite(tamanho, MAX_PACK_BYTES, "compactar/converter")
}

/// Valida o tamanho de cada `.bin` antes de ler ou planejar os jobs.
fn validar_limite_dos_bins(files: &[PathBuf]) -> Result<()> {
    for path in files {
        let nome = path
            .file_name()
            .map(|valor| valor.to_string_lossy().to_string())
            .unwrap_or_default();
        if !nome.to_lowercase().ends_with(".bin") {
            continue;
        }
        let tamanho = fs::metadata(path)
            .with_context(|| format!("não foi possível ler o tamanho de {nome}"))?
            .len();
        validar_limite_extracao(tamanho).with_context(|| {
            format!("arquivo .bin \"{nome}\" excede o limite de extração")
        })?;
    }
    Ok(())
}

fn somar_tamanhos(files: &[PathBuf]) -> Result<u64> {
    let mut total = 0u64;
    for path in files {
        let tamanho = fs::metadata(path)
            .with_context(|| format!("não foi possível ler o tamanho de {}", path.display()))?
            .len();
        total = total
            .checked_add(tamanho)
            .ok_or_else(|| anyhow!("tamanho total dos arquivos excede o máximo suportado"))?;
    }
    Ok(total)
}

/// Gera avisos (sem bloquear) para IDs numéricos duplicados ou ausentes no lote.
fn avisos_ids_numericos(files: &[PathBuf]) -> Vec<String> {
    let mut por_id: BTreeMap<u64, Vec<String>> = BTreeMap::new();
    for path in files {
        let nome = path
            .file_name()
            .map(|valor| valor.to_string_lossy().to_string())
            .unwrap_or_default();
        if let Some(id) = extract_numeric_id(&nome) {
            por_id.entry(id).or_default().push(nome);
        }
    }

    let mut avisos = Vec::new();
    let duplicados: Vec<String> = por_id
        .iter()
        .filter(|(_, nomes)| nomes.len() > 1)
        .map(|(id, nomes)| format!("{id} ({})", nomes.join(", ")))
        .collect();
    if !duplicados.is_empty() {
        avisos.push(format!(
            "IDs numéricos duplicados: {}.",
            duplicados.join("; ")
        ));
    }

    if let (Some(&min), Some(&max)) = (por_id.keys().next(), por_id.keys().next_back()) {
        let intervalo = (max - min).saturating_add(1);
        let lacunas = intervalo.saturating_sub(por_id.len() as u64);
        if lacunas > 0 {
            let mut ausentes = Vec::new();
            for id in min..=max {
                if !por_id.contains_key(&id) {
                    if ausentes.len() >= 50 {
                        break;
                    }
                    ausentes.push(id.to_string());
                }
            }
            let omitidos = lacunas.saturating_sub(ausentes.len() as u64);
            let sufixo = if omitidos > 0 {
                format!(" e mais {omitidos}")
            } else {
                String::new()
            };
            avisos.push(format!(
                "IDs numéricos ausentes na sequência: {}{}.",
                ausentes.join(", "),
                sufixo
            ));
        }
    }
    avisos
}

/// Lista apenas arquivos do nível superior da pasta, ordenados por ID numérico.
fn list_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .with_context(|| format!("não foi possível ler a pasta {}", dir.display()))?
        .filter_map(|entrada| entrada.ok())
        .map(|entrada| entrada.path())
        .filter(|path| path.is_file())
        .collect();
    sort_by_numeric_id(&mut files);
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
            selected_files: Vec::new(),
        }
    }

    fn request_com_bins(source: &Path, dest: &Path, selecionados: &[&str]) -> BatchRequest {
        BatchRequest {
            selected_files: selecionados.iter().map(|nome| nome.to_string()).collect(),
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
    fn list_bin_files_segue_ordem_numerica() {
        let dir = tempfile::tempdir().unwrap();
        let origem = dir.path().join("origem");
        fs::create_dir_all(&origem).unwrap();
        for nome in ["10.bin", "2.bin", "1.bin", "b.BIN", "a.bin"] {
            fs::write(origem.join(nome), b"x").unwrap();
        }
        let lista = list_bin_files(&origem.to_string_lossy());
        assert_eq!(
            lista,
            vec![
                "1.bin".to_string(),
                "2.bin".to_string(),
                "10.bin".to_string(),
                "a.bin".to_string(),
                "b.BIN".to_string()
            ]
        );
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

        let resultado = run(&request_com_bins(&origem, &destino, &["b_dois.bin"]), |_| {}).unwrap();
        assert_eq!((resultado.total, resultado.successes, resultado.failed), (1, 1, 0));
        assert_eq!(fs::read(destino.join("dois.txt")).unwrap(), b"conteudo dois");
        assert!(!destino.join("um.txt").exists());
        assert!(!destino.join("tres.txt").exists());

        // comparação de nome sem diferenciar maiúsculas/minúsculas
        let outro = dir.path().join("outro");
        let r2 = run(&request_com_bins(&origem, &outro, &["B_DOIS.BIN"]), |_| {}).unwrap();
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

        let resultado = run(&request_com_bins(&origem, &destino, &["lote.bin"]), |_| {}).unwrap();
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

        let inexistente = run(&request_com_bins(&origem, &destino, &["nao_existe.bin"]), |_| {})
            .unwrap_err()
            .to_string();
        assert!(inexistente.contains("não encontrado"), "erro: {inexistente}");

        for invalido in ["../fora.bin", "sub/oculto.bin", "sub\\oculto.bin", "nota.txt", "C:\\a.bin"] {
            let erro = run(&request_com_bins(&origem, &destino, &[invalido]), |_| {})
                .unwrap_err()
                .to_string();
            assert!(erro.contains("inválido"), "entrada {invalido}: {erro}");
        }
        // um nome válido junto com um inválido aborta tudo antes de processar
        let misto = run(
            &request_com_bins(&origem, &destino, &["a.bin", "nao_existe.bin"]),
            |_| {},
        )
        .unwrap_err()
        .to_string();
        assert!(misto.contains("não encontrado"), "erro: {misto}");
        assert_eq!(fs::read_dir(&destino).unwrap().count(), 0);
    }

    #[test]
    fn selected_files_vazio_extrai_todos() {
        let dir = tempfile::tempdir().unwrap();
        let origem = dir.path().join("origem");
        let destino = dir.path().join("destino");
        fs::create_dir_all(&origem).unwrap();
        fs::write(origem.join("a.bin"), bin_format::pack("a.txt", b"a").unwrap()).unwrap();
        fs::write(origem.join("b.bin"), bin_format::pack("b.txt", b"b").unwrap()).unwrap();

        let resultado = run(&request(&origem, &destino, Mode::Extract), |_| {}).unwrap();
        assert_eq!((resultado.total, resultado.successes, resultado.failed), (2, 2, 0));
        assert!(destino.join("a.txt").exists() && destino.join("b.txt").exists());
    }

    #[test]
    fn extrai_multiplos_bins_selecionados_com_deduplicacao() {
        let dir = tempfile::tempdir().unwrap();
        let origem = dir.path().join("origem");
        let destino = dir.path().join("destino");
        fs::create_dir_all(&origem).unwrap();
        for (bin, txt) in [("a_um.bin", "um.txt"), ("b_dois.bin", "dois.txt"), ("c_tres.bin", "tres.txt")] {
            fs::write(origem.join(bin), bin_format::pack(txt, txt.as_bytes()).unwrap()).unwrap();
        }

        let resultado = run(
            &request_com_bins(&origem, &destino, &["c_tres.bin", "a_um.bin", "A_UM.BIN"]),
            |_| {},
        )
        .unwrap();
        assert_eq!((resultado.total, resultado.successes, resultado.failed), (2, 2, 0));
        assert!(destino.join("um.txt").exists());
        assert!(destino.join("tres.txt").exists());
        assert!(!destino.join("dois.txt").exists());
    }

    #[test]
    fn extract_numeric_id_extrai_primeiro_numero() {
        assert_eq!(extract_numeric_id("1.wav"), Some(1));
        assert_eq!(extract_numeric_id("0001.wav"), Some(1));
        assert_eq!(extract_numeric_id("VOICEALL_002.wav"), Some(2));
        assert_eq!(extract_numeric_id("voz_10.wav"), Some(10));
        assert_eq!(extract_numeric_id("sem_numero.wav"), None);
        assert_eq!(extract_numeric_id("audio.mp3"), None);
    }

    fn ordenar_nomes(nomes: &[&str]) -> Vec<String> {
        let mut paths: Vec<PathBuf> = nomes.iter().map(PathBuf::from).collect();
        sort_by_numeric_id(&mut paths);
        paths
            .into_iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().to_string())
            .collect()
    }

    #[test]
    fn ordenacao_numerica_por_id() {
        assert_eq!(
            ordenar_nomes(&["10.wav", "2.wav", "1.wav", "003.wav", "20.wav"]),
            vec!["1.wav", "2.wav", "003.wav", "10.wav", "20.wav"]
        );
    }

    #[test]
    fn ordenacao_numerica_com_prefixo_e_sufixo() {
        assert_eq!(
            ordenar_nomes(&["voz_10.wav", "voz_2.wav", "voz_001.wav"]),
            vec!["voz_001.wav", "voz_2.wav", "voz_10.wav"]
        );
        assert_eq!(
            ordenar_nomes(&["VOICEALL_010.wav", "VOICEALL_002.wav"]),
            vec!["VOICEALL_002.wav", "VOICEALL_010.wav"]
        );
    }

    #[test]
    fn ordenacao_numerica_coloca_sem_numero_no_final() {
        assert_eq!(
            ordenar_nomes(&["zebra.wav", "10.wav", "alfa.wav", "2.wav", "beta.wav"]),
            vec!["2.wav", "10.wav", "alfa.wav", "beta.wav", "zebra.wav"]
        );
        // empate de ID usa o nome completo em minúsculas
        assert_eq!(
            ordenar_nomes(&["002.wav", "2.wav", "2.WAV"]),
            vec!["002.wav", "2.wav", "2.WAV"]
        );
    }

    #[test]
    fn pack_preserva_ordem_numerica_no_bin() {
        let dir = tempfile::tempdir().unwrap();
        let origem = dir.path().join("lote");
        let destino = dir.path().join("destino");
        fs::create_dir_all(&origem).unwrap();
        for nome in ["10.wav", "2.wav", "1.wav", "003.wav", "20.wav"] {
            fs::write(origem.join(nome), format!("conteudo {nome}")).unwrap();
        }

        let resultado = run(&request(&origem, &destino, Mode::Pack), |_| {}).unwrap();
        assert_eq!(resultado.bundled, 5);
        let pacote = fs::read(destino.join("lote.bin")).unwrap();
        let nomes: Vec<String> = bin_format::unpack_files(&pacote)
            .unwrap()
            .into_iter()
            .map(|arquivo| arquivo.name)
            .collect();
        assert_eq!(nomes, vec!["1.wav", "2.wav", "003.wav", "10.wav", "20.wav"]);
    }

    #[test]
    fn pack_gera_avisos_de_ids_duplicados_e_ausentes() {
        let avisos = avisos_ids_numericos(&[
            PathBuf::from("1.wav"),
            PathBuf::from("2.wav"),
            PathBuf::from("002.wav"),
            PathBuf::from("5.wav"),
        ]);
        let texto = avisos.join(" ");
        assert!(texto.contains("duplicados"), "avisos: {texto}");
        assert!(texto.contains("2.wav") && texto.contains("002.wav"), "avisos: {texto}");
        assert!(texto.contains("3, 4"), "avisos: {texto}");
        assert!(!texto.contains("1,"), "avisos: {texto}");

        let sem_problemas = avisos_ids_numericos(&[PathBuf::from("1.wav"), PathBuf::from("2.wav")]);
        assert!(sem_problemas.is_empty());
    }

    #[test]
    fn limites_de_tamanho_validam_no_limite_e_acima() {
        assert!(validar_limite_extracao(MAX_UNPACK_BYTES).is_ok());
        assert!(validar_limite_extracao(MAX_UNPACK_BYTES - 1).is_ok());
        let erro = validar_limite_extracao(MAX_UNPACK_BYTES + 1)
            .unwrap_err()
            .to_string();
        assert!(erro.contains("5 GB"), "erro: {erro}");

        assert!(validar_limite_compactacao(MAX_PACK_BYTES).is_ok());
        assert!(validar_limite_compactacao(MAX_PACK_BYTES - 1).is_ok());
        let erro = validar_limite_compactacao(MAX_PACK_BYTES + 1)
            .unwrap_err()
            .to_string();
        assert!(erro.contains("10 GB"), "erro: {erro}");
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
            selected_files: Vec::new(),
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
            selected_files: Vec::new(),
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
