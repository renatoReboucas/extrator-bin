mod audio_bank;
mod batch;
mod bin_format;
mod commands;
mod fallback;
mod ffmpeg;

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            commands::process_batch,
            commands::check_ffmpeg,
            commands::list_bin_files
        ])
        .run(tauri::generate_context!())
        .expect("erro ao iniciar o Extrator Bin");
}
