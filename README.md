# Extrator Bin

Aplicativo desktop para Windows (Tauri v2 + Rust + React/TypeScript + shadcn/ui) que:

- **Extrai lotes de `.bin` → formato original** (modo padrão):
  - envelopes criados pelo próprio app (`EXTRBIN1` individual e `EXTRBIN2` de lote — descompacta e confere SHA-256 de cada arquivo);
  - bancos de voz RIFF/WAVE como o `VOICEALL.BIN` (tabela de offsets + WAVs ATRAC3plus); o backend ainda suporta decodificação para WAV PCM via `ffmpeg` quando `decodePcm` é enviado;
  - `.bin` de terceiros reconhecidos por assinatura (`infer` + assinaturas de áudio) ou embrulhados em gzip/zlib/zip/bzip2/xz.
- **Converte todos os arquivos → um único `.bin`** (modo inverso): empacota todos os arquivos do nível superior da pasta de origem em **um só `.bin`**, em **ordem numérica por ID** no nome do arquivo (envelope de lote `EXTRBIN2` com nomes originais, tamanhos, SHA-256 de cada arquivo e compressão deflate automática quando compensa). Ao extrair esse `.bin`, todos os arquivos originais são restaurados.

A interface mostra o **progresso em tempo real** (barra, arquivo atual, contagem de sucessos e erros) e dispara **toasts** de sucesso, aviso ou erro ao final — além da lista detalhada de falhas por arquivo.

## Pré-requisitos (Windows)

| Ferramenta | Para quê | Como instalar |
| --- | --- | --- |
| **Node.js 20+** (testado com 26) | frontend e CLI do Tauri | <https://nodejs.org> ou `winget install OpenJS.NodeJS.LTS` |
| **Rust (rustup, toolchain `stable-x86_64-pc-windows-msvc`)** | backend | veja abaixo |
| **Visual Studio Build Tools — carga “Desenvolvimento para desktop com C++”** | linker MSVC exigido pelo Rust no Windows | `winget install Microsoft.VisualStudio.2022.BuildTools` (ou o instalador do VS Build Tools marcando “Desenvolvimento para desktop com C++”) |
| **WebView2 Runtime** | renderizar a interface | já vem no Windows 11; no Windows 10 instale em <https://developer.microsoft.com/microsoft-edge/webview2/> |
| **ffmpeg** (opcional) | decodificar WAVs ATRAC3+ para WAV PCM | `winget install Gyan.FFmpeg` (precisa estar no `PATH`) |

### Instalando o Rust no Windows

1. Instale o `rustup`:
   ```powershell
   winget install --id Rustlang.Rustup -e
   ```
   (ou baixe o `rustup-init.exe` em <https://rustup.rs>).
2. Feche e reabra o terminal para o `PATH` incluir `%USERPROFILE%\.cargo\bin`.
3. Garanta a toolchain MSVC como padrão:
   ```powershell
   rustup default stable-x86_64-pc-windows-msvc
   ```
4. Confira a instalação:
   ```powershell
   rustc --version
   cargo --version
   ```
   Nesta máquina de desenvolvimento: `rustc 1.100.1` e `cargo 1.100.1`.
5. Se o `cargo` reclamar de `link.exe` não encontrado, instale os **Build Tools** com a carga C++ (item acima) e reinicie o terminal.

Verifique também o Node:
```powershell
node --version
npm --version
```

## Como rodar em desenvolvimento

```powershell
npm install
npm run tauri dev
```

O Tauri sobe o Vite em `http://localhost:1420`, compila o backend Rust em modo debug e abre a janela do app.

Para testar só o frontend no navegador (sem os comandos Rust): `npm run dev`.

## Testes

```powershell
cargo test --manifest-path src-tauri/Cargo.toml
```

66 testes unitários cobrindo:

- `bin_format`: round-trip do envelope individual (`EXTRBIN1`) e do envelope de lote (`EXTRBIN2`, com vários arquivos, arquivo vazio, compressível e incompressível), sanitização de nomes (`../`, caminhos, caracteres inválidos no Windows), rejeição de magic/flags/contagem/tamanho/SHA-256 inválidos e limite de 5 GB na extração;
- `audio_bank`: detecção do banco RIFF/WAVE, deduplicação de offsets, recorte de cada WAV, rejeição de WAV truncado;
- `fallback`: detecção de WAV/MP3/AAC/AMR/MIDI/AIFF/OGG/FLAC/WMA/M4A/PNG, descompactação de gzip, zlib, zip, bzip2 e xz, limite de 5 GB;
- `ffmpeg`: decodificação PCM real e mensagem de erro legível (esses dois testes são pulados automaticamente se o `ffmpeg` não estiver no PATH);
- `batch`: round-trip completo `vários arquivos → um único .bin → vários arquivos`, pasta vazia sem gerar `.bin`, colisão no `.bin` gerado (`origem (1).bin`) e na extração (`arquivo (1).ext`), lote corrompido contado como uma falha, extração de banco sintético com offsets repetidos e padding, `.bin` de terceiros, erro por arquivo sem interromper o lote, ordenação numérica por ID (prefixos/sufixos, sem número ao final, preservada no `EXTRBIN2`) e avisos de IDs duplicados/ausentes, limites de 5 GB para extrair e 10 GB para compactar (no limite e acima), seleção múltipla de `.bin` (lista vazia = todos, múltiplos selecionados com deduplicação/caixa, nome inexistente/inválido aborta tudo), validação de pastas e de subpastas ignoradas.

### Teste opcional com o `VOICEALL.BIN` real

Se você tiver uma amostra real, aponte a variável de ambiente `EXTRABIN_SAMPLE`:

```powershell
$env:EXTRABIN_SAMPLE = "C:\caminho\VOICEALL.BIN"
cargo test --manifest-path src-tauri\Cargo.toml banco_real -- --nocapture
```

O teste valida 259 WAVs extraídos (a amostra de 9.986.048 bytes tem 312 entradas com offsets repetidos). Para testar também a decodificação PCM (exige `ffmpeg` no PATH):

```powershell
$env:EXTRABIN_SAMPLE_FFMPEG = "1"
cargo test --manifest-path src-tauri\Cargo.toml banco_real -- --nocapture
```

## Gerar o executável

```powershell
npm run tauri build
```

Saídas (dependendo do alvo configurado em `src-tauri/tauri.conf.json`):

- executável standalone: `src-tauri\target\release\extrator-bin.exe`
- instalador NSIS: `src-tauri\target\release\bundle\nsis\Extrator Bin_0.1.0_x64-setup.exe`

## Uso

1. Em **Pasta de origem**, clique em **Selecionar** e escolha:
   - **Selecionar pasta**: extrai todos os `.bin` do nível superior da pasta em lote (ou empacota todos os arquivos, no modo de conversão);
   - **Selecionar arquivo .bin**: no modo de extração, processa **somente** esse `.bin`; o campo mostra o caminho do arquivo escolhido. Escolher uma pasta depois volta para o lote.
2. Selecione a **pasta de destino** (precisa ser diferente da pasta de origem).
3. Escolha o modo no **Switch**:
   - desligado (padrão): **Extrair `.bin` → original** — processa os arquivos `.bin` do nível superior da origem;
   - ligado: **Converter para `.bin`** — empacota **todos** os arquivos do nível superior da origem em **um único `.bin`** chamado `<nome-da-pasta>.bin` (ex.: pasta `origem` → `origem.bin`), em ordem numérica por ID. Para restaurar, use o modo de extração com esse `.bin` na origem.
   - O card de modo mostra os limites: **até 5 GB para extrair/descompactar** e **até 10 GB para compactar/converter**, destacando o limite do modo atual.
4. WAVs ATRAC3+ de bancos de voz sem decodificação exigem um player compatível (ex.: vgmstream/foobar2000 com plugin, ou o próprio ffmpeg) para tocar.
5. Clique em **Iniciar processamento** e acompanhe a barra de progresso. Ao final, um toast resume o resultado e os erros aparecem listados por arquivo.

Subpastas não são processadas. Arquivos existentes no destino nunca são sobrescritos: o app cria `nome (1).ext`, `nome (2).ext` etc. (o mesmo vale para o `.bin` gerado: `origem (1).bin`).

### Posso renomear um `.bin` manualmente?

Sim. Renomeie no Explorer mantendo a extensão `.bin` e o arquivo no nível superior da pasta de origem.

- Envelopes do app (`EXTRBIN1`/`EXTRBIN2`): os nomes internos ficam preservados; renomear o `.bin` não altera os arquivos extraídos.
- Banco de voz (ex.: `VOICEALL.BIN`): o nome do `.bin` define o prefixo dos WAVs (`MEU.bin` → `MEU_001.wav`…).
- `.bin` de terceiros: o nome vira a base da saída; a extensão real vem do conteúdo.
- Sem extensão `.bin`, o modo de extração ignora o arquivo.
- No modo Pack, o nome do `.bin` gerado vem do nome da pasta de origem, não do arquivo renomeado.

A ordenação dos arquivos usa o primeiro número contínuo do nome (sem a extensão), por exemplo `1.wav`, `2.wav`, `003.wav`, `10.wav`, `VOICEALL_002.wav`; arquivos sem número ficam ao final, em ordem alfabética. No modo de conversão, IDs duplicados ou lacunas na sequência geram avisos (sem bloquear). Arquivos `.bin` acima de 5 GB não são extraídos, e pastas cujos arquivos somam mais de 10 GB não são convertidas.

## Documentação

- [`docs/arquitetura.md`](docs/arquitetura.md) — estrutura de pastas, fluxo React ↔ Rust, comandos e testes.
- [`docs/formato-binario.md`](docs/formato-binario.md) — envelopes `EXTRBIN1`/`EXTRBIN2` byte a byte, banco RIFF/WAVE ATRAC3+, fallback e crates.

## Limitações conhecidas

- O modo inverso (`→ .bin`) gera o envelope de lote reversível do app (`EXTRBIN2`); ele **não** remonta um banco RIFF/WAVE original como o `VOICEALL.BIN`.
- WAVs ATRAC3+ extraídos sem decodificação exigem um player compatível (ex.: vgmstream/foobar2000 com plugin, ou o próprio ffmpeg) para tocar.
- `.bin` de terceiros só são reconhecidos por assinatura ou invólucro comum; formatos proprietários desconhecidos geram erro por arquivo com o prefixo hexadecimal exibido.
