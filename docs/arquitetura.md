# Arquitetura

## Visão geral

```
┌──────────────────────────────┐        invoke / Channel        ┌──────────────────────────────┐
│  Frontend (React + TS + UI)  │  ───────────────────────────▶  │  Backend Rust (Tauri v2)     │
│  src/App.tsx                 │  process_batch(request, ch)    │  commands.rs                 │
│  shadcn/ui + Tailwind + sonner│ ◀───────────────────────────  │  batch.rs → bin_format.rs    │
│                              │  BatchProgress / BatchResult   │           audio_bank.rs      │
└──────────────────────────────┘                                │           fallback.rs        │
                                                                │           ffmpeg.rs          │
                                                                └──────────────────────────────┘
```

- A janela é uma WebView2 carregando o bundle Vite (em dev, `http://localhost:1420`; em produção, `dist/` embutido no executável).
- O frontend nunca toca no sistema de arquivos diretamente: só abre os diálogos nativos de pasta (plugin `dialog`) e chama comandos Rust via `invoke`.
- `process_batch` roda dentro de `tauri::async_runtime::spawn_blocking`, então a UI não congela. O progresso volta em tempo real por um `tauri::ipc::Channel<BatchProgress>`.

## Estrutura de pastas

```
extrator-bin/
├─ index.html
├─ package.json / package-lock.json
├─ vite.config.ts / tsconfig.json
├─ README.md
├─ docs/
│  ├─ arquitetura.md
│  └─ formato-binario.md
├─ src/                              # frontend
│  ├─ main.tsx
│  ├─ App.tsx                        # tela única: pastas, modo, progresso, erros, toasts
│  ├─ index.css                      # Tailwind v4 + variáveis de tema shadcn
│  ├─ vite-env.d.ts
│  ├─ lib/utils.ts                   # cn() (clsx + tailwind-merge)
│  └─ components/ui/                 # componentes shadcn/ui
│     ├─ alert.tsx  button.tsx  card.tsx  checkbox.tsx
│     ├─ input.tsx  label.tsx  progress.tsx  sonner.tsx  switch.tsx
└─ src-tauri/                        # backend
   ├─ Cargo.toml / Cargo.lock
   ├─ build.rs
   ├─ tauri.conf.json
   ├─ capabilities/default.json      # permissões: core:default + dialog:default
   ├─ icons/
   └─ src/
      ├─ main.rs                     # entrypoint: chama extrator_bin_lib::run()
      ├─ lib.rs                      # registra plugin de diálogo e comandos
      ├─ commands.rs                 # comandos Tauri (process_batch, check_ffmpeg)
      ├─ batch.rs                    # planejamento e execução do lote + testes
      ├─ bin_format.rs               # envelopes EXTRBIN1/EXTRBIN2 (lote) + testes
      ├─ audio_bank.rs               # banco RIFF/WAVE (VOICEALL.BIN) + testes
      ├─ fallback.rs                 # detecção de .bin de terceiros + testes
      └─ ffmpeg.rs                   # checagem e decodificação PCM via ffmpeg + testes
```

## Backend Rust

| Módulo | Responsabilidade |
| --- | --- |
| `bin_format.rs` | `pack_bundle([(nome, bytes)])` → envelope de lote `EXTRBIN2` (todos os arquivos em um `.bin`, deflate automático no bloco inteiro); `unpack_files(bytes)` → valida magic/flags/contagem/tamanho/SHA-256 e devolve `Vec<{ name, data }>` (aceita `EXTRBIN1` e `EXTRBIN2`); `file_count(bytes)` → prévia da quantidade de saídas; `pack`/`unpack`/`peek_name` do envelope individual `EXTRBIN1`; `is_envelope` e `sanitize_name` (remove diretórios e caracteres inválidos no Windows). |
| `audio_bank.rs` | `detect(bytes)` → identifica a tabela inicial de offsets `u32 LE` que apontam para `RIFF....WAVE`, deduplica e ordena; `wav_slice(bytes, offset)` → recorta o WAV usando o tamanho RIFF. |
| `fallback.rs` | `detect_foreign(bytes)` → tenta assinaturas de áudio (MP3 frame sync, AAC ADTS, AMR, MIDI, AIFF, FLAC, OGG, WAV, M4A, WMA) e `infer`; se nada bater, descompacta gzip/zlib/zip/bzip2/xz (até 2 níveis, limite de 512 MiB) e tenta de novo; por fim `infer` para imagens/documentos etc. |
| `ffmpeg.rs` | `is_available()` → testa `ffmpeg -version` sem abrir janela de console (`CREATE_NO_WINDOW`); `decode_to_pcm_wav(entrada, saída)` → grava em arquivo temporário e renomeia, devolvendo erro legível com o stderr do ffmpeg. |
| `batch.rs` | Valida pastas (existem, não vazias, origem ≠ destino), lista arquivos do nível superior, classifica cada `.bin` (`Envelope(qtd)`, `Bank`, `Foreign`) ou, no modo `Pack`, cria um único `PackBundle` com todos os arquivos nomeado como `<pasta-de-origem>.bin`; processa item a item, evita sobrescrita com sufixo ` (n)`, coleta erros sem interromper o lote e emite `BatchProgress`. `BatchResult` inclui `output` (nome do `.bin` gerado) e `bundled` (quantos arquivos entraram nele). |
| `commands.rs` | `#[tauri::command] process_batch(request, on_progress)`, `check_ffmpeg()` e `list_bin_files(source_dir)` (lista os `.bin` do nível superior da origem para o seletor da UI). |
| `lib.rs` | `tauri::Builder` com `tauri_plugin_dialog` e os comandos registrados (`process_batch`, `check_ffmpeg`, `list_bin_files`). |

### Decisão de tipo de `.bin` (modo extração)

```text
lê os primeiros bytes do arquivo
├─ começa com "EXTRBIN1" ou "EXTRBIN2"? → JobKind::Envelope(qtd)  (unpack → qtd saídas)
├─ tabela de offsets RIFF/WAVE?          → JobKind::Bank            (N WAVs → N saídas)
└─ senão                                 → JobKind::Foreign         (fallback → 1 saída ou erro)
```

No modo `Pack`, todos os arquivos do nível superior viram um único job `JobKind::PackBundle`: a saída é um só `<nome-da-pasta-de-origem>.bin` no destino (`total = 1`; se a pasta estiver vazia, nenhum job é criado). Ao extrair esse `.bin`, `unpack_files` devolve todos os arquivos e cada um conta como uma saída no progresso. Se o lote não puder ser aberto (corrompido/truncado), conta como uma única falha e o total é ajustado.

**Escolha de um `.bin` específico (modo extração):** `BatchRequest.selectedFile` é opcional. Quando preenchido, `batch::run` valida que é um nome simples terminado em `.bin` (sem `/`, `\` ou `..`) presente no nível superior da origem e filtra a lista para processar somente esse arquivo — os demais `.bin` da pasta são ignorados. Nome inválido ou inexistente aborta com erro claro antes de processar qualquer coisa. A UI obtém a lista pelo comando `list_bin_files` (mesma ordenação de `list_files`), mostra “Todos os N arquivos .bin (lote)” como opção padrão e avisa, quando N > 1, que o lote é o padrão e que escolher um item ignora os outros. O botão **“Escolher .bin…”** abre o seletor nativo de arquivos filtrado por `.bin`; ao escolher, o app define `sourceDir` como a pasta do arquivo, guarda o nome em `pendingBinRef` (para o efeito de listagem não limpar a escolha) e seleciona o arquivo na lista. Se o arquivo escolhido estiver na pasta já carregada, apenas marca a opção correspondente. A seleção manual de uma nova pasta de origem volta para o modo lote.

### Progresso e resultado

```ts
type BatchProgress = { processed: number; total: number; currentFile: string; successes: number; failed: number };
type BatchResult   = {
  total: number; successes: number; failed: number;
  errors: { file: string; message: string }[]; notes: string[];
  output: string | null;   // nome do .bin gerado no modo converter
  bundled: number;         // arquivos incluídos nesse .bin
};
```

- `total` é a soma das saídas de todos os jobs (um banco com 259 WAVs conta 259; um lote de arquivos convertido em um `.bin` conta 1 na conversão e N na extração).
- Um evento é emitido logo após o planejamento (`0/N`), antes de cada item (`currentFile`) e depois de cada item.
- `notes` traz avisos, como “ffmpeg não encontrado; WAVs extraídos sem decodificar”.

## Frontend

- `App.tsx` concentra o estado: `sourceDir`, `destDir`, `mode` (`extract` | `pack`), `ffmpegAvailable`, `decodePcm`, `running`, `progress`, `errors`, `notes`, `binFiles`, `selectedBin` e `pendingBinRef`. No modo `extract`, um efeito chama `list_bin_files` sempre que `sourceDir` muda (com flag de cancelamento para respostas fora de ordem) e zera a seleção — exceto quando há um `.bin` escolhido por “Escolher .bin…”, que é preservado; o `<select>` “Arquivo .bin para extrair” usa `<option value="">` para o lote e os nomes para seleção individual, e o botão “Escolher .bin…” abre o diálogo de arquivos filtrado por `.bin`. No modo `pack`, o toast de sucesso usa `bundled` e `output` (ex.: “4 arquivos convertidos em origem.bin”); falha na conversão vira um toast de erro específico.
- Ao abrir, chama `invoke("check_ffmpeg")` para habilitar (ou não) o checkbox de decodificação PCM.
- Validações antes de chamar o backend: pastas preenchidas e diferentes — falhas viram `toast.error`.
- Durante a execução: botão vira **Processando…** com `Loader2` girando; seletores, switch e checkbox ficam desabilitados; o card de progresso mostra barra determinada (`processed / total`), arquivo atual, contagem parcial de sucessos/erros (ou estado pulsante “Lendo a pasta de origem…” antes do primeiro evento).
- Ao final: toast de sucesso (tudo ok), aviso (parte falhou ou pasta vazia/sem `.bin`) ou erro (tudo falhou); avisos de `notes` viram toasts informativos; erros aparecem em `Alert` com lista rolável; exceções do `invoke` viram `toast.error`. Os toasts aparecem no canto superior direito, com botão de fechar (`closeButton` do sonner).
- Layout responsivo: a janela pode ser reduzida até 360 px de largura; abaixo de `sm` (640 px) os campos de pasta empilham o botão “Selecionar”, os cards reduzem o padding e textos longos quebram linha sem gerar rolagem horizontal.
- Tema visual: Tailwind CSS v4 (`@import "tailwindcss"` + `@theme inline`) com as variáveis de cor do shadcn/ui em `src/index.css`.

## Fluxo de uma execução

```text
Usuário clica "Iniciar processamento"
  → App.tsx valida pastas
  → cria Channel<BatchProgress> e chama invoke("process_batch", { request, onProgress })
    → commands.rs: spawn_blocking(batch::run)
      → batch.rs: valida, lista arquivos, planeja jobs, emite progresso
      → para cada item: bin_format / audio_bank / fallback / ffmpeg → escreve no destino
      → Channel envia BatchProgress → App.tsx atualiza barra e contadores
    ← BatchResult
  → App.tsx mostra lista de erros/avisos e dispara o toast final
```

## Testes

- Todos os testes ficam em módulos `#[cfg(test)]` dentro de cada arquivo Rust e usam `tempfile` para pastas temporárias; nenhum serviço externo é necessário.
- Os testes de `ffmpeg` e o teste `banco_real_*` se auto-desativam quando o `ffmpeg` ou a variável `EXTRABIN_SAMPLE` não estão presentes.
- Comandos:
  ```powershell
  cargo test --manifest-path src-tauri\Cargo.toml
  npm run build          # checagem TypeScript + bundle Vite
  npm run tauri build    # executável + instalador
  ```
