use tauri::ipc::Channel;

use crate::batch::{self, BatchProgress, BatchRequest, BatchResult};
use crate::ffmpeg;

/// Processa o lote em uma thread separada e envia o progresso pelo `Channel`.
#[tauri::command]
pub async fn process_batch(
    request: BatchRequest,
    on_progress: Channel<BatchProgress>,
) -> Result<BatchResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        batch::run(&request, |progresso| {
            let _ = on_progress.send(progresso);
        })
    })
    .await
    .map_err(|erro| format!("erro interno ao processar o lote: {erro}"))?
    .map_err(|erro| format!("{erro:#}"))
}

/// Informa se o ffmpeg está disponível no PATH para decodificar áudio.
#[tauri::command]
pub fn check_ffmpeg() -> bool {
    ffmpeg::is_available()
}

/// Lista os arquivos `.bin` do nível superior da pasta de origem.
#[tauri::command]
pub fn list_bin_files(source_dir: String) -> Vec<String> {
    batch::list_bin_files(&source_dir)
}
